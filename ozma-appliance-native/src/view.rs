use crate::layout::{Area, Card};
use crate::{Event, Model};
#[path = "widgets/cache.rs"]
mod cache;
#[path = "composition.rs"]
mod composition;
#[path = "widgets/images.rs"]
mod images;
#[path = "media_art.rs"]
pub(crate) mod media_art;
#[path = "widgets/plots.rs"]
mod plots;
#[path = "scrubber.rs"]
mod scrubber;
use ab_glyph::{point, Font, FontRef, PxScale, ScaleFont};
use std::io::{self, Write};
const W: usize = 1280;
const H: usize = 720;
const FOCUS_INSET: usize = 4;

pub struct Canvas {
    host: Option<crate::accessibility::Host>,
    large: bool,
    scan: Option<&'static str>,
    glyphs: cache::Glyphs,
    artwork: media_art::Cache,
    frame: Option<cache::Frame>,
    adjustment: Option<String>,
    notice: Option<crate::layout::Outcome>,
    scrubber: Option<crate::layout::Scrubber>,
    scalar: Option<crate::layout::ScalarPanel>,
    geometry: Option<f32>,
    damage: Option<Area>,
    clip: Area,
    card_bounds: Option<Area>,
    overflow: bool,
    presented: Vec<u32>,
    image_generation: Option<u64>,
    images: images::Images,
    pixels: Vec<u32>,
    font: FontRef<'static>,
}
impl Canvas {
    pub fn enable_accessibility(&mut self) -> Result<(), String> {
        self.host =
            crate::accessibility::Host::open().map_err(|e| format!("Accessibility socket: {e}"))?;
        Ok(())
    }
    pub fn announce(&mut self, model: &Model) {
        if let Some(host) = &mut self.host {
            host.publish(model);
        }
    }

    pub fn new() -> Self {
        Self {
            host: None,
            large: std::env::var("OZMA_LARGE_TEXT").as_deref() == Ok("1"),
            scan: None,
            glyphs: Default::default(),
            artwork: Default::default(),
            frame: None,
            adjustment: None,
            notice: None,
            scrubber: None,
            scalar: None,
            geometry: None,
            damage: None,
            clip: cache::FULL,
            card_bounds: None,
            overflow: false,
            presented: vec![0; W * H],
            image_generation: None,
            images: images::Images::default(),
            pixels: vec![0; W * H],
            font: FontRef::try_from_slice(include_bytes!("../assets/Lato-Bold.ttf")).unwrap(),
        }
    }
    fn rect(&mut self, x: usize, y: usize, w: usize, h: usize, r: usize, c: u32) {
        if let Some(b) = self.card_bounds {
            self.overflow |= x < b.x || y < b.y || x + w > b.x + b.w || y + h > b.y + b.h;
        }
        let r = r.min(w / 2).min(h / 2);
        let clip = self.clip;
        for row in y.max(clip.y)..(y + h).min(clip.y + clip.h) {
            let i = row - y;
            let dy = r.saturating_sub(i.min(h - 1 - i));
            let dx = r - ((r * r - dy * dy) as f32).sqrt() as usize;
            let left = (x + dx).max(clip.x);
            let right = (x + w - dx).min(clip.x + clip.w);
            if left < right {
                self.pixels[row * W + left..row * W + right].fill(0xff000000 | c);
            }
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
        let size = if self.large {
            let cap = card.map_or(44., |c| c.area.h as f32 * 0.54);
            (size * 1.3).min(cap).max(size)
        } else {
            size
        };
        let tracking = card.map_or(0., |c| c.theme.tracking);
        let limit = card.map_or(1100., |c| {
            let inset = if self.frame.as_ref().is_some_and(|f| f.feature) {
                24.min(c.area.w / 4)
            } else {
                10
            };
            (c.area.w - 2 * inset) as f32
        });
        let font = self.font.as_scaled(PxScale::from(size));
        let width: f32 = s
            .chars()
            .map(|ch| font.h_advance(font.glyph_id(ch)) + tracking)
            .sum();
        let scale = (limit / width.max(1.)).min(1.);
        let font = self.font.as_scaled(PxScale::from(size * scale));
        let x = match card.map(|c| c.align.as_str()) {
            Some("left") => center - limit / 2.,
            Some("right") => center + limit / 2. - width * scale,
            _ => center - width * scale / 2.,
        };
        self.glyph_line(s, point(x, baseline), font.scale(), tracking * scale, color);
    }
    fn glyph_line(
        &mut self,
        s: &str,
        origin: ab_glyph::Point,
        scale: PxScale,
        tracking: f32,
        color: u32,
    ) {
        let font = self.font.as_scaled(scale);
        let mut x = origin.x;
        for ch in s.chars() {
            let mut g = font.scaled_glyph(ch);
            g.position = point(x, origin.y);
            x += font.h_advance(g.id) + tracking;
            if let Some(mask) = self.glyphs.get(&self.font, g) {
                if mask.alpha.is_empty() {
                    continue;
                }
                let height = mask.alpha.len() / mask.width;
                if let Some(b) = self.card_bounds {
                    self.overflow |= mask.x < b.x as i32
                        || mask.y < b.y as i32
                        || mask.x + mask.width as i32 > (b.x + b.w) as i32
                        || mask.y + height as i32 > (b.y + b.h) as i32;
                }
                let clip = self.clip;
                let left = (clip.x as i32 - mask.x).max(0) as usize;
                let right = (((clip.x + clip.w) as i32 - mask.x).max(0) as usize).min(mask.width);
                if left >= right {
                    continue;
                }
                let top = (clip.y as i32 - mask.y).max(0) as usize;
                let bottom = ((clip.y + clip.h) as i32 - mask.y).max(0) as usize;
                for j in top..bottom.min(height) {
                    let row = &mask.alpha[j * mask.width..(j + 1) * mask.width];
                    let v = mask.y + j as i32;
                    for (i, &a) in row[left..right].iter().enumerate() {
                        let u = mask.x + (left + i) as i32;
                        let p = &mut self.pixels[v as usize * W + u as usize];
                        let mix = |shift: u32| {
                            ((((color >> shift) & 255) as f32 * a
                                + ((*p >> shift) & 255) as f32 * (1. - a))
                                as u32)
                                << shift
                        };
                        *p = 0xff000000 | mix(16) | mix(8) | mix(0);
                    }
                }
            }
        }
    }
    pub fn draw(&mut self, m: &Model) -> &[u32] {
        self.draw_interactive(m, None)
    }
    pub fn damage(&self) -> Option<(usize, usize, usize, usize)> {
        self.damage.map(|a| (a.x, a.y, a.w, a.h))
    }
    pub fn presented(&self) -> &[u32] {
        &self.presented
    }
    pub fn draw_interactive(&mut self, m: &Model, pressed: Option<usize>) -> &[u32] {
        self.draw_feedback(m, pressed, 0)
    }
    pub fn enable_async_artwork(&mut self) {
        self.artwork.enable_async();
    }
    pub fn poll_artwork(&mut self) -> bool {
        self.artwork.poll()
    }
    pub fn artwork_timeout(&self, timeout: std::time::Duration) -> std::time::Duration {
        if self.artwork.pending() {
            timeout.min(std::time::Duration::from_millis(16))
        } else {
            timeout
        }
    }
    pub fn draw_feedback(&mut self, m: &Model, pressed: Option<usize>, highlight: u8) -> &[u32] {
        self.draw_motion(m, pressed, highlight, None)
    }
    pub fn draw_motion(
        &mut self,
        m: &Model,
        pressed: Option<usize>,
        highlight: u8,
        geometry: Option<f32>,
    ) -> &[u32] {
        self.announce(m);
        let next = cache::Frame::new(m, pressed, highlight, &mut self.artwork);
        let first_frame = self.frame.is_none();
        let mut dirty = self
            .frame
            .as_ref()
            .map_or(Some(cache::Dirty::Region(cache::FULL)), |old| {
                next.dirty(old, m)
            });
        if self.scan != m.scan_label() || (self.scan.is_some() && self.notice != m.notice_state()) {
            self.scan = m.scan_label();
            dirty = Some(cache::Dirty::Region(cache::FULL));
        }
        let scrubber = m.scrubber();
        let scalar = m.scalar_panel();
        if self.geometry != geometry {
            self.geometry = geometry;
            if dirty.is_none() && scalar == self.scalar {
                self.damage = None;
                self.frame = Some(next);
                if let Some(card) = m.focus.and_then(|i| m.cards.get(i)) {
                    self.repaint(m, pressed, card.area);
                }
                if m.feature && scalar.is_some_and(|s| s.brightness) {
                    self.repaint(m, pressed, composition::ART);
                }
                return &self.presented;
            }
            dirty = Some(cache::Dirty::Region(cache::FULL));
        }
        if scalar != self.scalar {
            self.scalar = scalar;
            dirty = Some(cache::Dirty::Region(cache::FULL));
        }
        let adjustment = if scrubber.is_none() {
            m.adjustment_footer()
        } else {
            None
        };
        if self.adjustment != adjustment
            || self.scrubber != scrubber
            || self.notice != m.notice_state()
        {
            self.notice = m.notice_state();
            self.scrubber = scrubber;
            self.adjustment = adjustment;
            dirty = Some(cache::Dirty::Region(if dirty.is_some() {
                cache::FULL
            } else {
                Area {
                    x: 0,
                    y: scrubber::TOP,
                    w: W,
                    h: H - scrubber::TOP,
                }
            }));
        }
        self.damage = None;
        let Some(dirty) = dirty else {
            return &self.presented;
        };
        self.frame = Some(next);
        // Preserve the original screen-clipped text even for oversized glyphs.
        self.clip = match dirty {
            _ if self.overflow => cache::FULL,
            cache::Dirty::Region(region) => region,
            cache::Dirty::Borders(cards, header) => {
                if let Some(area) = header {
                    self.repaint(m, pressed, area);
                }
                for a in cards.into_iter().flatten() {
                    // Beyond the focused panel's rounded corners both states
                    // have identical backing. Replay overlays inside each strip.
                    let side = m.panels.pad(a) + FOCUS_INSET;
                    let edge = side + m.panels.radius;
                    if a.w <= side * 2 || a.h <= edge * 2 {
                        self.repaint(m, pressed, a);
                        continue;
                    }
                    for y in [a.y, a.y + a.h - edge] {
                        self.repaint(m, pressed, Area { y, h: edge, ..a });
                    }
                    for x in [a.x, a.x + a.w - side] {
                        self.repaint(
                            m,
                            pressed,
                            Area {
                                x,
                                y: a.y + edge,
                                w: side,
                                h: a.h - 2 * edge,
                            },
                        );
                    }
                }
                return &self.presented;
            }
        };
        self.overflow = false;
        self.paint(m, pressed);
        if first_frame {
            self.presented.copy_from_slice(&self.pixels);
            self.damage = Some(cache::FULL);
            return &self.presented;
        }
        if self.overflow && (self.clip.w != W || self.clip.h != H) {
            self.clip = cache::FULL;
            self.paint(m, pressed);
        }
        self.publish();
        &self.presented
    }
    fn repaint(&mut self, m: &Model, pressed: Option<usize>, clip: Area) {
        self.clip = clip;
        self.paint(m, pressed);
        self.publish();
    }
    fn publish(&mut self) {
        // Images may write beyond the clip in scratch storage. Only publish
        // fully composited rows inside the dirty region, after all overlays.
        let a = self.clip;
        for y in a.y..a.y + a.h {
            let start = y * W + a.x;
            let src = &self.pixels[start..start + a.w];
            let dst = &mut self.presented[start..start + a.w];
            if src != dst {
                let mut pairs = src.iter().zip(dst.iter());
                let first = pairs.position(|(p, q)| p != q).unwrap();
                let last = pairs
                    .rposition(|(p, q)| p != q)
                    .map_or(first, |i| first + 1 + i);
                dst[first..=last].copy_from_slice(&src[first..=last]);
                let row = Area {
                    x: a.x + first,
                    y,
                    w: last - first + 1,
                    h: 1,
                };
                self.damage = Some(self.damage.map_or(row, |b| b.union(row)));
            }
        }
    }
    fn paint(&mut self, m: &Model, pressed: Option<usize>) {
        self.paint_content(m, pressed);
        if let Some(label) = self.scan {
            let y = if self.notice.is_some() { 0 } else { 682 };
            self.rect(0, y, W, 38, 0, 0);
            self.text(
                &format!("Tab   ·   Next      OK   ·   {label}"),
                640.,
                (y + 28) as f32,
                26.,
                0xffff00,
            );
        }
    }
    fn paint_content(&mut self, m: &Model, pressed: Option<usize>) {
        let t = m.theme;
        let clip = self.clip;
        if m.ambient_home() {
            self.rect(clip.x, clip.y, clip.w, clip.h, 0, 0xff000000);
            for (index, c) in m.cards.iter().enumerate() {
                let a = c.area;
                if !clip.intersects(a) {
                    continue;
                }
                self.card_bounds = Some(a);
                if index == 0 {
                    self.line(&c.value, 224., 300., 104., t.foreground, Some(c));
                } else {
                    let x = (a.x + a.w / 2) as f32;
                    self.line(&c.label, x, 520., 26., t.muted, Some(c));
                    self.line(&c.value, x, 573., 36., t.foreground, Some(c));
                }
            }
            self.card_bounds = None;
            return;
        }
        self.rect(clip.x, clip.y, clip.w, clip.h, 0, t.background);
        if let (Some(p), Event::Display(s)) = (&m.picker, &m.event) {
            if let Some(rows) = p.rows(s) {
                self.paint_picker(m, p.row, rows);
                return;
            }
        }
        if m.feature {
            self.feature(m);
        } else {
            self.rect(70, 50, 32, 32, 16, t.accent);
            self.rect(78, 58, 16, 16, 8, t.background);
            self.text("Ozma", 159., 78., 38., t.foreground);
            let tag = "DISPLAY";
            self.text(tag, 1122., 75., 22., t.muted);
            self.rect(70, 115, 1140, 1, 0, t.track);
        }
        #[allow(unreachable_patterns)]
        match &m.event {
            Event::Display(snapshot) => {
                if self.image_generation != Some(snapshot.generation) {
                    self.images = images::Images::default();
                    self.image_generation = Some(snapshot.generation);
                }
                if !m.feature {
                    self.text(&m.title, 640., 141., 35., t.foreground);
                }
                for (i, c) in m.cards.iter().enumerate() {
                    let a = c.area;
                    if !clip.intersects(a) {
                        continue;
                    }
                    self.card_bounds = Some(a);
                    let down = pressed == Some(i) && c.action.is_some();
                    let focus = m.focus == Some(i) || down;
                    let t = c.theme;
                    let pad = m.panels.pad(a);
                    if c.action.is_some() {
                        self.rect(
                            a.x + pad,
                            a.y + pad,
                            a.w - pad * 2,
                            a.h - pad * 2,
                            m.panels.border_radius,
                            if down {
                                t.foreground
                            } else if focus {
                                focus_color(
                                    t.accent,
                                    t.foreground,
                                    self.frame.as_ref().unwrap().highlight,
                                )
                            } else {
                                t.track
                            },
                        );
                    }
                    let pad = pad
                        + if focus {
                            FOCUS_INSET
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
                        m.panels.radius,
                        if down { t.track } else { t.panel },
                    );
                    if let Some(panel) = self
                        .scalar
                        .filter(|_| m.focus == Some(i) && a.w >= 520 && a.h >= 250)
                    {
                        let cx = a.x + a.w / 2;
                        let presets = panel.presets(a).next().is_some();
                        let cy = a.y + a.h / 2 - if presets { 46 } else { 0 };
                        let value = |n| {
                            if panel.brightness {
                                format!("{n}%")
                            } else {
                                crate::layout::timestamp(n)
                            }
                        };
                        let draft = panel.draft.unwrap_or(panel.actual);
                        let color = if panel.draft.is_some() {
                            0xffcc72
                        } else {
                            t.accent
                        };
                        let label = match (panel.waiting, panel.draft, panel.brightness) {
                            (true, _, false) => "REQUESTED DURATION",
                            (_, Some(_), false) => "PREVIEW DURATION",
                            (true, _, _) => "REQUESTED",
                            (_, Some(_), _) => "PREVIEW",
                            (_, _, true) => "BRIGHTNESS",
                            _ => "SET DURATION",
                        };
                        self.text(label, cx as f32, (cy - 78) as f32, 24., color);
                        self.text(
                            &value(draft),
                            cx as f32,
                            (cy + 14) as f32,
                            92.,
                            t.foreground,
                        );
                        if panel.brightness {
                            let width = (a.w - 120).min(780);
                            let left = cx - width / 2;
                            let pos = |v: u32| left + width * v as usize / 100;
                            self.rect(left, cy + 48, width, 10, 5, t.track);
                            self.rect(left, cy + 48, pos(panel.actual) - left, 10, 5, t.accent);
                            self.rect(pos(panel.actual) - 10, cy + 43, 20, 20, 10, t.accent);
                            if panel.draft.is_some() {
                                let mark = left
                                    + (width as f32 * self.geometry.unwrap_or(draft as f32) / 100.)
                                        .round() as usize;
                                self.rect(mark - 3, cy + 35, 6, 36, 3, color);
                            }
                        } else {
                            let width = (a.w - 120).min(780);
                            let left = cx - width / 2;
                            let displayed = self.geometry.unwrap_or(draft as f32);
                            let extent = panel.actual.max(draft).max(displayed.ceil() as u32);
                            let scale = [60, 300, 900, 1800, 3600, 10800, 21600, 43200, 86400]
                                .into_iter()
                                .find(|&n| n >= extent)
                                .unwrap_or(extent);
                            let pos =
                                |v: f32| left + (width as f32 * v / scale as f32).round() as usize;
                            let live = pos(panel.actual as f32);
                            for i in 0..=60 {
                                let x = left + width * i / 60;
                                let h = if i % 5 == 0 { 24 } else { 12 };
                                self.rect(
                                    x - 2,
                                    cy + 53 - h / 2,
                                    4,
                                    h,
                                    2,
                                    if x <= live { t.accent } else { t.track },
                                );
                            }
                            self.rect(live - 7, cy + 46, 14, 14, 7, t.accent);
                            if panel.draft.is_some() {
                                self.rect(pos(displayed) - 3, cy + 34, 6, 38, 3, color);
                            }
                            self.text("0", left as f32, (cy + 98) as f32, 20., t.muted);
                            let end = if scale < 3600 {
                                format!("{} min", scale / 60)
                            } else {
                                format!("{} h", scale / 3600)
                            };
                            self.text(&end, (left + width) as f32, (cy + 98) as f32, 20., t.muted);
                        }
                        if panel.draft.is_some() {
                            self.text(
                                &format!(
                                    "{}   {}",
                                    if panel.brightness {
                                        "Current"
                                    } else {
                                        "Set duration"
                                    },
                                    value(panel.actual)
                                ),
                                cx as f32,
                                (cy + 102) as f32,
                                26.,
                                t.muted,
                            );
                        }
                        if presets {
                            for (setting, r) in panel.presets(a) {
                                let x = r.x + r.w / 2;
                                let selected = draft == setting;
                                self.rect(
                                    r.x,
                                    r.y,
                                    r.w,
                                    r.h,
                                    14,
                                    if selected { color } else { t.track },
                                );
                                let label = m.preset_label(setting).unwrap_or("");
                                let size = 22_f32
                                    .min((r.w - 10) as f32 / label.chars().count().max(1) as f32);
                                self.text(
                                    label,
                                    x as f32,
                                    (cy + 160) as f32,
                                    size,
                                    if selected { t.background } else { t.foreground },
                                );
                            }
                            if let Some(buttons) = panel.buttons(a) {
                                for (r, label) in buttons.into_iter().zip(["Cancel", "Apply"]) {
                                    let apply = label == "Apply";
                                    self.rect(
                                        r.x,
                                        r.y,
                                        r.w,
                                        r.h,
                                        14,
                                        if apply { t.accent } else { t.track },
                                    );
                                    self.text(
                                        label,
                                        (r.x + r.w / 2) as f32,
                                        (r.y + 29) as f32,
                                        23.,
                                        if apply { t.background } else { t.foreground },
                                    );
                                }
                            } else if !panel.waiting {
                                self.text(
                                    "PgUp / PgDn   ·   Presets",
                                    cx as f32,
                                    (cy + 204) as f32,
                                    20.,
                                    t.muted,
                                );
                            }
                        }
                        continue;
                    }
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
                    if a.h < 76 || (m.feature && a.h < 110) {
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
                    if both && snapshot.definition["layout"]["navigation"] == "spatial" {
                        self.line(&c.label, x, y - 3., 36., t.foreground, Some(c));
                        self.line(&c.value, x, y + 36., 24., t.muted, Some(c));
                        continue;
                    }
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
                self.card_bounds = None;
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
        if let Some(seek) = self.scrubber.take() {
            self.paint_scrubber(&seek);
            self.scrubber = Some(seek);
            return;
        }
        let adjustment = m.adjustment_footer();
        if let Some(state) = self.notice {
            let y = if m.feature { 694 } else { 662 };
            self.rect(308, y - 28, 664, 44, 22, t.panel);
            self.text(m.outcome_label(state), 640., y as f32, 25., state.color());
            return;
        }
        self.text(
            if let Some(footer) = &adjustment {
                footer
            } else if m.focus.is_none() {
                "Back   ·   Exit"
            } else {
                "Arrows / Tab   ·   Select          OK   ·   Confirm          Back   ·   Exit"
            },
            640.,
            if m.feature { 698. } else { 662. },
            24.,
            t.muted,
        );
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

fn highlight_color(accent: u32, foreground: u32, strength: u8) -> u32 {
    let weight = u32::from(strength);
    let channel = |shift: u32| {
        let a = (accent >> shift) & 255;
        let b = (foreground >> shift) & 255;
        ((a * (255 - weight) + b * weight + 127) / 255) << shift
    };
    channel(16) | channel(8) | channel(0)
}

// Authored cards may intentionally use their accent as the label colour.
// Keep focus feedback visible without changing text or artwork blending.
pub(crate) fn focus_color(accent: u32, foreground: u32, strength: u8) -> u32 {
    let target = if accent == foreground {
        if accent == 0xffffff {
            0x909090
        } else {
            0xffffff
        }
    } else {
        foreground
    };
    highlight_color(accent, target, strength)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(canvas: &mut Canvas, m: &Model, pressed: Option<usize>) {
        check_feedback(canvas, m, pressed, 0);
    }

    fn check_feedback(canvas: &mut Canvas, m: &Model, pressed: Option<usize>, highlight: u8) {
        let before = canvas.presented().to_vec();
        canvas.draw_feedback(m, pressed, highlight);
        let mut fresh = Canvas::new();
        let expected = fresh.draw_feedback(m, pressed, highlight);
        assert!(canvas.presented() == expected);
        let mut changed = None;
        for (i, (old, new)) in before.iter().zip(expected).enumerate() {
            if old != new {
                let p = Area {
                    x: i % W,
                    y: i / W,
                    w: 1,
                    h: 1,
                };
                changed = Some(changed.map_or(p, |b: Area| b.union(p)));
            }
        }
        assert_eq!(canvas.damage(), changed.map(|a| (a.x, a.y, a.w, a.h)));
    }

    #[test]
    fn larger_text_changes_glyph_coverage_and_preserves_focus_damage() {
        let mut model = Model::default();
        model.update(Event::Display(crate::load("examples/pages.json").unwrap()));
        model.key(crate::Key::Ok);
        let mut normal = Canvas::new();
        normal.large = false;
        let mut large = Canvas::new();
        large.large = true;
        assert!(normal.draw(&model) != large.draw(&model));
        model.key(crate::Key::Next);
        let mut fresh = Canvas::new();
        fresh.large = true;
        assert!(large.draw(&model) == fresh.draw(&model));
    }

    #[test]
    fn feature_readings_repaint_geometry_and_clear_to_static_art() {
        use serde_json::json;
        let mut s = crate::load("examples/studio.json").unwrap();
        s.definition["layout"] =
            json!({"type":"row","children":[{"text":"Focus","action":"select"}]});
        s.definition["fields"][0]["key"] = json!("timer.level");
        let mut m = Model::default();
        let mut canvas = Canvas::new();
        let a = composition::ART;
        for (motif, kind) in [
            ("time", "remaining"),
            ("lighting", "brightness"),
            ("workspace", "progress"),
        ] {
            s.definition["meta"]["ozma_ir"]["composition"] = json!({
                "mode":"feature", "anchor":"focus", "motifs":{"7":motif},
                "readings":{"7":{"field":"timer.level","kind":kind}}
            });
            s.values.remove("timer.level");
            m.update(Event::Display(s.clone()));
            let fallback = canvas.draw(&m).to_vec();
            let mut shapes = Vec::new();
            for n in [0, 50, 100] {
                s.values.insert("timer.level".into(), json!(n));
                m.update(Event::Display(s.clone()));
                check(&mut canvas, &m, None);
                let (x, y, w, h) = canvas.damage().unwrap();
                assert!(x >= a.x && y >= a.y && x + w <= a.x + a.w && y + h <= a.y + a.h);
                // Exclude the caption: each level must change the illustration itself.
                let shape: Vec<_> = canvas
                    .presented()
                    .chunks_exact(W)
                    .skip(a.y)
                    .take(a.h)
                    .flat_map(|row| &row[a.x..a.x + 320])
                    .copied()
                    .collect();
                assert!(!shapes.contains(&shape));
                shapes.push(shape);
                canvas.draw(&m);
                assert_eq!(canvas.damage(), None);
            }
            for bad in [
                json!(101),
                json!(-1),
                json!(50.0),
                json!(true),
                json!("50"),
                json!(null),
            ] {
                s.values.insert("timer.level".into(), bad);
                m.update(Event::Display(s.clone()));
                check(&mut canvas, &m, None);
                assert!(canvas.presented() == fallback);
            }
            s.values.insert("timer.level".into(), json!(50));
            for bad in [
                json!({"07":{"field":"timer.level","kind":kind}}),
                json!({"7":{"field":1,"kind":kind}}),
                json!({"7":{"field":"timer.level","kind":if motif=="time" {"progress"} else {"remaining"}}}),
                json!([kind]),
                json!({"7":{"field":"timer.level","kind":kind,"extra":true}}),
            ] {
                let mut wrong = s.clone();
                wrong.definition["meta"]["ozma_ir"]["composition"]["readings"] = bad;
                m.update(Event::Display(wrong));
                assert!(canvas.draw(&m) == fallback);
            }
            let mut wrong = s.clone();
            wrong.definition["fields"][0]["type"] = json!("real");
            m.update(Event::Display(wrong));
            assert!(canvas.draw(&m) == fallback);
        }
    }

    #[test]
    fn feature_media_repaints_copy_and_art_independently() {
        use serde_json::json;
        let mut s = crate::load("examples/studio.json").unwrap();
        s.definition["layout"] = json!({"type":"row","navigation":"spatial","children":[
            {"text":"Film", "action_id":11}, {"text":"Film", "action":"select"}
        ]});
        let mut hint = json!({"mode":"feature","anchor":"focus","motifs":{"11":"cinema"}});
        let mut m = Model::default();
        let mut canvas = Canvas::new();
        let mut draw = |canvas: &mut Canvas, m: &mut Model, hint: &serde_json::Value| {
            s.definition["meta"]["ozma_ir"]["composition"] = hint.clone();
            m.update(Event::Display(s.clone()));
            check(canvas, m, None);
        };
        draw(&mut canvas, &mut m, &hint);
        let fallback = canvas.presented().to_vec();
        let red = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAADUlEQVR4nGP4z8AARAAI/gH/xp559wAAAABJRU5ErkJggg==";
        hint["media"]["11"] = json!({"role":"cover","artwork":red,"accent":"#123456"});
        draw(&mut canvas, &mut m, &hint);
        let a = composition::ART;
        let middle = a.x + a.w / 2;
        assert_eq!(canvas.presented()[a.y * W + middle], 0xff123456);
        assert_eq!(canvas.presented()[(a.y + 90) * W + middle], 0xffff0000);
        assert!(canvas.damage().unwrap().0 >= a.x);
        hint["media"]["11"]["caption"] = json!("2025 · Nature");
        draw(&mut canvas, &mut m, &hint);
        let (x, _, w, _) = canvas.damage().unwrap();
        assert!(x + w <= a.x);
        for role in ["poster", "thumbnail", "backdrop"] {
            hint["media"]["11"]["role"] = json!(role);
            draw(&mut canvas, &mut m, &hint);
            assert!(canvas.damage().unwrap().0 >= a.x);
        }
        check(&mut canvas, &m, None);
        assert_eq!(canvas.damage(), None);
        assert_eq!(m.key(crate::Key::Right), None);
        check(&mut canvas, &m, None);
        assert!(canvas.frame.as_ref().unwrap().art.is_none());
        hint["artwork"] = json!(false);
        draw(&mut canvas, &mut m, &hint);
        assert!(canvas.frame.as_ref().unwrap().art.is_none());
        hint["artwork"] = json!(true);
        hint["mode"] = json!("grid");
        draw(&mut canvas, &mut m, &hint);
        assert!(m.focused_media().is_none());
        hint["mode"] = json!("feature");
        hint["media"]["11"]["caption"] = json!("Do not leave this caption behind");
        for bad in [
            "file:///tmp/a.png",
            "https://example.org",
            "data:image/png;base64,AAAA",
            &red[..red.len() - 8],
        ] {
            hint["media"]["11"]["artwork"] = json!(bad);
            draw(&mut canvas, &mut m, &hint);
            assert!(canvas.presented() == fallback);
        }
    }

    #[test]
    fn feature_art_tracks_wire_ids_even_with_identical_copy() {
        use crate::layout::Motif;
        use serde_json::json;
        let mut s = crate::load("examples/studio.json").unwrap();
        s.definition["layout"] = json!({"type":"row","navigation":"spatial","children":[
            {"text":"Audio", "action_id":11}, {"text":"Audio", "action":"select"}
        ]});
        s.definition["meta"]["ozma_ir"]["composition"] = json!({"mode":"feature","anchor":"focus"});
        let mut m = Model::default();
        let mut canvas = Canvas::new();
        m.update(Event::Display(s.clone()));
        let landscape = canvas.draw(&m).to_vec();
        let motifs = &mut s.definition["meta"]["ozma_ir"]["composition"]["motifs"];
        *motifs = json!({"11":"cinema", "7":"audio"});
        m.update(Event::Display(s.clone()));
        assert_eq!(m.motif(), Some(Motif::Cinema));
        check(&mut canvas, &m, None);
        assert!(canvas.presented() != landscape);
        assert_eq!(m.key(crate::Key::Right), None);
        assert_eq!(m.motif(), Some(Motif::Audio));
        check(&mut canvas, &m, None);
        assert!(canvas.damage().unwrap().1 < 200);

        // A changed definition resets navigation. Hold focus on the second
        // action to isolate artwork damage from the focus border.
        s.definition["layout"]["start_action_id"] = json!(7);
        let art = composition::ART;
        let mut seen = Vec::new();
        for name in [
            "cinema",
            "audio",
            "workspace",
            "lighting",
            "play",
            "time",
            "TIME",
        ] {
            s.definition["meta"]["ozma_ir"]["composition"]["motifs"]["7"] = json!(name);
            m.update(Event::Display(s.clone()));
            check(&mut canvas, &m, None);
            let (x, y, w, h) = canvas.damage().unwrap();
            assert!(x >= art.x && y >= art.y && x + w <= art.x + art.w && y + h <= art.y + art.h);
            let image: Vec<_> = canvas
                .presented()
                .chunks_exact(W)
                .skip(art.y)
                .take(art.h)
                .flat_map(|row| &row[art.x..art.x + art.w])
                .copied()
                .collect();
            assert!(!seen.contains(&image));
            seen.push(image);
            canvas.draw(&m);
            assert_eq!(canvas.damage(), None);
        }
        assert_eq!(m.motif(), None);
        assert!(canvas.presented()[..200 * W] == landscape[..200 * W]);
        for bad in [
            json!(["audio"]),
            json!({"07":"audio"}),
            json!({"7":true}),
            json!({"7":" audio"}),
        ] {
            s.definition["meta"]["ozma_ir"]["composition"]["motifs"] = bad;
            m.update(Event::Display(s.clone()));
            assert_eq!(m.motif(), None);
        }
    }

    #[test]
    fn feature_follows_focus_and_live_text_without_new_targets() {
        use serde_json::json;
        let mut s = crate::load("examples/studio.json").unwrap();
        s.definition["layout"]["navigation"] = json!("spatial");
        s.definition["layout"]["children"][2]["children"][1] =
            json!({"label":"{source}","text":"{output}","action":"audio"});
        let mut m = Model::default();
        let mut canvas = Canvas::new();
        m.update(Event::Display(s.clone()));
        let baseline = canvas.draw(&m).to_vec();
        let targets = m.cards.iter().map(|c| c.action.clone()).collect::<Vec<_>>();
        s.definition["meta"]["ozma_ir"]["composition"] = json!({"mode":"feature","anchor":"other"});
        m.update(Event::Display(s.clone()));
        assert!(canvas.draw(&m) == baseline);
        s.definition["meta"]["ozma_ir"]["composition"] =
            json!({"mode":"feature","anchor":"focus","action_id":11});
        m.update(Event::Display(s.clone()));
        assert!(m.feature);
        assert!(m.cards.iter().map(|c| &c.action).eq(&targets));
        assert!(m
            .cards
            .iter()
            .all(|c| c.area.y >= 212 && c.area.y + c.area.h <= 664));
        check(&mut canvas, &m, None);
        assert_eq!(m.key(crate::Key::Right), None);
        assert_eq!(m.focus, Some(5));
        check_feedback(&mut canvas, &m, None, 128);
        assert!(canvas.damage().unwrap().1 < 200);
        for key in ["output", "source"] {
            s.values.insert(key.into(), json!("Wé".repeat(40)));
            m.update(Event::Display(s.clone()));
            check(&mut canvas, &m, None);
            assert!(canvas.damage().unwrap().1 < 200);
        }
        check(&mut canvas, &m, None);
        assert_eq!(canvas.damage(), None);
        s.definition["layout"] = json!({"start_page":"ambient","ambient_page":"ambient",
            "pages":{"ambient":{"text":"12:00","navigate":"controls"},"controls":{"action":"audio"}}});
        m.update(Event::Display(s));
        assert!(!m.feature);
        check(&mut canvas, &m, None);
        assert_eq!(m.key(crate::Key::Ok), None);
        assert!(m.feature);
        check(&mut canvas, &m, None);
    }

    #[test]
    fn appearance_changes_and_focus_match_full_damage() {
        use serde_json::json;
        let mut canvas = Canvas::new();
        let mut m = Model::default();
        let original = crate::load("examples/studio.json").unwrap();
        m.update(Event::Display(original.clone()));
        check(&mut canvas, &m, None);
        let baseline = canvas.presented().to_vec();
        let mut snapshot = original.clone();
        for hints in [
            json!({"material":true,"density":-1,"shape":"circle","palette":"#fff","typography":{}}),
            json!({"shape":"rounded"}),
            json!({"density":"comfortable","shape":"rounded"}),
            json!({"density":"compact","shape":"square","material":"matte","typography":"technical","palette":"warm"}),
            json!({"material":"luminous","typography":"editorial","palette":"cool"}),
        ] {
            snapshot.definition["meta"]["ozma_ir"]["appearance"] = hints.clone();
            m.update(Event::Display(snapshot.clone()));
            check(&mut canvas, &m, None);
            if hints["material"] == true {
                assert!(canvas.presented() == baseline);
                assert_eq!(canvas.damage(), None);
                continue;
            }
            assert!(canvas.presented() != baseline);
            assert_eq!(m.key(crate::Key::Right), None);
            check_feedback(&mut canvas, &m, None, 128);
            check(&mut canvas, &m, m.focus);
            check(&mut canvas, &m, None);
        }
        m.update(Event::Display(original));
        check(&mut canvas, &m, None);
        assert!(canvas.presented() == baseline);
    }

    #[test]
    fn appearance_supplies_defaults_below_explicit_theme_layers() {
        use serde_json::json;
        let mut s = crate::load("examples/studio.json").unwrap();
        s.definition["meta"]["ozma_ir"]["appearance"] = json!({
            "material":"luminous", "palette":"warm", "typography":"technical"
        });
        s.definition["theme"] = json!({"colors":{"accent":"#65f1c2"}});
        s.definition["layout"]["children"][1]["style"] = json!({
            "surface":"#123456", "typography":{"tracking":0,"size_px":30}
        });
        let mut m = Model::default();
        m.update(Event::Display(s.clone()));
        assert_eq!(m.theme.accent, 0x65f1c2);
        assert_eq!(m.theme.panel, 0x453127);
        assert_eq!(m.cards[0].theme.tracking, 1.5);
        let t = m.cards[3].theme;
        assert_eq!(t.panel, 0x123456);
        assert_eq!(t.tracking, 0.);
        assert_eq!(t.size, Some(30.));
        s.definition["layout"]["theme"] = json!("light");
        m.update(Event::Display(s));
        assert_eq!(m.theme.panel, 0xffffff);
        assert_eq!(m.theme.accent, 0x006952);
    }

    #[test]
    fn interrupted_highlight_and_press_match_full_damage() {
        let mut canvas = Canvas::new();
        let mut m = Model::default();
        m.update(Event::Display(crate::load("examples/studio.json").unwrap()));
        check(&mut canvas, &m, None);
        let initial = canvas.presented().to_vec();
        let first = m.focus;
        assert_eq!(m.key(crate::Key::Right), None);
        assert_ne!(first, m.focus);
        check_feedback(&mut canvas, &m, None, 160);
        check_feedback(&mut canvas, &m, None, 40);
        assert!(canvas.damage().is_some());
        check_feedback(&mut canvas, &m, None, 40);
        assert_eq!(canvas.damage(), None);
        assert!(matches!(
            m.key(crate::Key::Ok),
            Some(crate::Action::Invoke { .. })
        ));
        check(&mut canvas, &m, m.focus);
        check_feedback(&mut canvas, &m, None, 160);
        m.focus = first;
        check_feedback(&mut canvas, &m, None, 160);
        check(&mut canvas, &m, None);
        assert!(canvas.presented() == initial);
    }

    #[test]
    fn incremental_actions_and_screen_changes_match_fresh() {
        let mut canvas = Canvas::new();
        let mut m = Model::default();
        let mut s = crate::load("examples/studio.json").unwrap();
        m.update(Event::Display(s.clone()));
        check(&mut canvas, &m, None);
        assert_eq!(canvas.damage(), Some((0, 0, W, H)));
        canvas.draw(&m);
        assert_eq!(canvas.damage(), None);
        check(&mut canvas, &m, m.focus);
        let (_, _, w, h) = canvas.damage().unwrap();
        assert!(w <= m.cards[4].area.w && h <= m.cards[4].area.h);
        check(&mut canvas, &m, None);
        m.focus = Some(5);
        check(&mut canvas, &m, None);
        s.generation += 1;
        m.update(Event::Display(s.clone()));
        check(&mut canvas, &m, None);
        assert_eq!(canvas.image_generation, Some(s.generation));
        for event in [
            Event::Pair("123456".into()),
            Event::Status("Ready".into()),
            Event::Display(s),
        ] {
            m.update(event);
            check(&mut canvas, &m, None);
        }
    }

    #[test]
    fn focus_replays_only_edges_and_preserves_overlays() {
        let mut canvas = Canvas::new();
        let mut m = Model::default();
        m.update(Event::Display(crate::load("examples/pages.json").unwrap()));
        m.key(crate::Key::Ok);
        m.focus = Some(0);
        check(&mut canvas, &m, None);
        // A scratch sentinel verifies that neither card interior is repainted
        // or copied into the published frame on a pure focus transition.
        let centers = [0, 1].map(|i| {
            let a = m.cards[i].area;
            (a.y + a.h / 2) * W + a.x + a.w / 2
        });
        for index in centers {
            canvas.pixels[index] = 0;
        }
        m.focus = Some(1);
        check(&mut canvas, &m, None);
        assert!(centers.iter().all(|&i| canvas.pixels[i] == 0));

        // Put the upper card's border underneath the lower card's text.
        m.cards[1].area.y = m.cards[0].area.y + m.cards[0].area.h / 2;
        check(&mut canvas, &m, None);
        m.focus = Some(0);
        check(&mut canvas, &m, None);
        m.focus = Some(1);
        m.cards[0].value = "Updated".into();
        check(&mut canvas, &m, Some(1));
        m.focus = Some(0);
        check(&mut canvas, &m, Some(1));
        m.focus = None;
        check(&mut canvas, &m, None);
    }

    #[test]
    fn overlapping_cards_and_clipped_glyphs_match_fresh() {
        let mut canvas = Canvas::new();
        let mut m = Model::default();
        m.update(Event::Display(crate::load("examples/rich.json").unwrap()));
        m.cards[1].area.x -= 80;
        m.cards[2].area.x -= 160;
        check(&mut canvas, &m, None);
        m.cards[0].fraction = Some(0.2);
        check(&mut canvas, &m, None);
        m.cards[1].points.push((std::time::Instant::now(), 12.));
        check(&mut canvas, &m, None);
        m.cards[4].area = Area {
            x: 0,
            y: 0,
            w: 100,
            h: 300,
        };
        m.cards[4].label.clear();
        m.cards[4].align = "left".into();
        m.cards[4].theme.size = Some(160.);
        check(&mut canvas, &m, None);
        m.cards[4].value = "j".into();
        check(&mut canvas, &m, None);
        m.cards.remove(4);
        check(&mut canvas, &m, None);
    }
}
