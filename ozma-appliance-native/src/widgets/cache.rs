use super::{Area, Card, Event, Model, H, W};
use ab_glyph::{Font, FontRef, Glyph};
use std::collections::HashMap;

// Keep original floating-point coverage: quantizing it changes RGB rounding.
pub(super) struct Mask {
    pub x: i32,
    pub y: i32,
    pub width: usize,
    pub alpha: Vec<f32>,
}

const MAX_ENTRIES: usize = 1024;
const MAX_SAMPLES: usize = 512 * 1024;
#[derive(Default)]
pub(super) struct Glyphs {
    // One font, uniform scale. Exact positions preserve rasterizer rounding.
    masks: HashMap<(u16, u32, u32, u32), Option<Mask>>,
    samples: usize,
}

impl Glyphs {
    pub fn get(&mut self, font: &FontRef<'_>, g: Glyph) -> Option<&Mask> {
        let key = (
            g.id.0,
            g.scale.x.to_bits(),
            g.position.x.to_bits(),
            g.position.y.to_bits(),
        );
        if !self.masks.contains_key(&key) {
            let mask = font.outline_glyph(g).map(|outline| {
                let b = outline.px_bounds();
                let width = b.width() as usize;
                let mut alpha = vec![0.; width * b.height() as usize];
                outline.draw(|i, j, a| alpha[j as usize * width + i as usize] = a);
                Mask {
                    x: b.min.x as i32,
                    y: b.min.y as i32,
                    width,
                    alpha,
                }
            });
            let count = mask.as_ref().map_or(0, |m| m.alpha.len());
            // UI scales are capped at 160px, well below the sample budget.
            if self.masks.len() >= MAX_ENTRIES || self.samples + count > MAX_SAMPLES {
                self.masks.clear();
                self.samples = 0;
            }
            self.samples += count;
            self.masks.insert(key, mask);
        }
        self.masks[&key].as_ref()
    }
}

#[cfg(test)]
#[test]
fn glyph_masks_reuse_coverage_and_stay_bounded() {
    use ab_glyph::point;
    let font = FontRef::try_from_slice(include_bytes!("../../assets/Lato-Bold.ttf")).unwrap();
    let mut cache = Glyphs::default();
    for (ch, size, count) in [(' ', 12., MAX_ENTRIES + 1), ('W', 140., 100)] {
        for i in 0..count {
            let g = font
                .glyph_id(ch)
                .with_scale_and_position(size, point(i as f32, 180.));
            cache.get(&font, g.clone());
            let samples = cache.samples;
            cache.get(&font, g);
            assert_eq!(cache.samples, samples);
            assert!(cache.masks.len() <= MAX_ENTRIES && samples <= MAX_SAMPLES);
        }
    }
}

pub(super) const FULL: Area = Area {
    x: 0,
    y: 0,
    w: W,
    h: H,
};

impl Area {
    pub(super) fn intersects(self, b: Area) -> bool {
        self.x < b.x + b.w && b.x < self.x + self.w && self.y < b.y + b.h && b.y < self.y + self.h
    }

    pub(super) fn union(self, b: Area) -> Area {
        let x = self.x.min(b.x);
        let y = self.y.min(b.y);
        Area {
            x,
            y,
            w: (self.x + self.w).max(b.x + b.w) - x,
            h: (self.y + self.h).max(b.y + b.h) - y,
        }
    }
}

#[derive(PartialEq)]
enum Screen {
    Display(u64, String),
    Pair(String),
    Status(String),
    #[cfg(feature = "network")]
    Scene,
}

#[derive(PartialEq)]
struct Widget {
    bounds: (usize, usize, usize, usize),
    kind: String,
    label: String,
    value: String,
    align: String,
    image: Option<String>,
    colors: [u32; 5],
    size: Option<f32>,
    tracking: f32,
    vertical: bool,
    fill: bool,
    fraction: Option<f64>,
    segments: usize,
    peak: Option<f64>,
    range: Option<(f64, f64)>,
    points: Vec<f64>,
    actionable: bool,
    pressed: bool,
}

impl Widget {
    fn new(c: &Card, pressed: bool) -> Self {
        let a = c.area;
        let t = c.theme;
        Self {
            bounds: (a.x, a.y, a.w, a.h),
            kind: c.kind.clone(),
            label: c.label.clone(),
            value: c.value.clone(),
            align: c.align.clone(),
            image: c.image.clone(),
            colors: [t.panel, t.foreground, t.muted, t.accent, t.track],
            size: t.size,
            tracking: t.tracking,
            vertical: c.vertical,
            fill: c.fill,
            fraction: c.fraction,
            segments: c.segments,
            peak: c.peak.map(|p| p.0),
            range: c.range,
            points: c.points.iter().map(|p| p.1).collect(),
            actionable: c.action.is_some(),
            pressed,
        }
    }
}

pub(super) struct Frame {
    picker: Option<(usize, [(String, usize, usize); 4])>,
    pub(super) feature: bool,
    pub(super) motif: Option<crate::layout::Motif>,
    pub(super) art: Option<super::media_art::Art>,
    pub(super) caption: String,
    panels: crate::layout::Panels,
    screen: Screen,
    colors: [u32; 5],
    focus: Option<usize>,
    pub highlight: u8,
    widgets: Vec<Widget>,
}

impl Frame {
    pub fn new(
        m: &Model,
        pressed: Option<usize>,
        highlight: u8,
        cache: &mut super::media_art::Cache,
    ) -> Self {
        let t = m.theme;
        let screen = match &m.event {
            Event::Display(s) => Screen::Display(s.generation, m.title.clone()),
            Event::Pair(s) => Screen::Pair(s.clone()),
            Event::Status(s) => Screen::Status(s.chars().take(72).collect()),
            #[cfg(feature = "network")]
            Event::Scene(_) | Event::Receipt(_) | Event::MediaResult(..) => Screen::Scene,
        };
        let motif = m.motif();
        let media = m.focused_media();
        cache.set_generation(match &screen {
            Screen::Display(generation, _) => Some(*generation),
            _ => None,
        });
        let art = super::media_art::Art::new(
            media.filter(|_| motif != Some(crate::layout::Motif::Hidden)),
            cache,
            m.feature_image.as_ref().filter(|im| im.matches(m)),
        );
        let caption = media
            .filter(|_| art.as_ref().is_some_and(|image| image.decoded()))
            .and_then(|v| v["caption"].as_str())
            .filter(|s| s.len() <= 512 && !s.chars().any(char::is_control))
            .unwrap_or_default()
            .trim()
            .to_owned();
        Self {
            screen,
            picker: m.picker.as_ref().and_then(|p| {
                let Event::Display(s) = &m.event else {
                    return None;
                };
                Some((
                    p.row,
                    p.rows(s)?
                        .map(|(label, n, total)| (label.to_owned(), n, total)),
                ))
            }),
            feature: m.feature,
            motif,
            art,
            caption,
            panels: m.panels,
            colors: [t.background, t.foreground, t.muted, t.accent, t.track],
            focus: m.focus,
            highlight,
            widgets: m
                .cards
                .iter()
                .enumerate()
                .map(|(i, c)| Widget::new(c, pressed == Some(i)))
                .collect(),
        }
    }

    pub fn dirty(&self, old: &Self, m: &Model) -> Option<Dirty> {
        if self.picker != old.picker
            || self.screen != old.screen
            || self.feature != old.feature
            || self.panels != old.panels
            || self.colors != old.colors
            || self.focus.is_some() != old.focus.is_some()
            || self.widgets.len() != old.widgets.len()
        {
            return Some(Dirty::Region(FULL));
        }
        fn focused(frame: &Frame) -> Option<(&String, &String)> {
            frame
                .focus
                .and_then(|i| frame.widgets.get(i))
                .map(|w| (&w.label, &w.value))
        }
        let mut dirty = (self.feature
            && (focused(self) != focused(old) || self.caption != old.caption))
            .then_some(super::composition::COPY);
        if self.motif != old.motif || self.art != old.art {
            let art = super::composition::ART;
            dirty = Some(dirty.map_or(art, |a| a.union(art)));
        }
        let mut widgets_changed = false;
        for ((new, prev), c) in self.widgets.iter().zip(&old.widgets).zip(&m.cards) {
            if new.bounds != prev.bounds || new.image != prev.image {
                return Some(Dirty::Region(FULL));
            }
            if new != prev {
                widgets_changed = true;
                dirty = Some(dirty.map_or(c.area, |a: Area| a.union(c.area)));
            }
        }
        if self.focus != old.focus || self.highlight != old.highlight {
            let cards = [old.focus, self.focus].map(|i| i.and_then(|i| m.cards.get(i)));
            if let [Some(a), Some(b)] = cards {
                // Image scaling depends on the focus inset, unlike text and plots.
                if !widgets_changed && a.image.is_none() && b.image.is_none() {
                    // Only COPY/ART can be dirty here. Keep that damage separate
                    // so the gap between header and borders stays untouched.
                    return Some(Dirty::Borders(
                        [Some(a.area), (self.focus != old.focus).then_some(b.area)],
                        dirty,
                    ));
                }
            }
            for c in cards.into_iter().flatten() {
                dirty = Some(dirty.map_or(c.area, |a| a.union(c.area)));
            }
        }
        dirty.map(Dirty::Region)
    }
}

pub(super) enum Dirty {
    Region(Area),
    Borders([Option<Area>; 2], Option<Area>),
}

#[test]
fn feature_focus_splits_header_only_when_card_interiors_are_unchanged() {
    use super::composition::{ART, COPY};
    use serde_json::json;
    let mut s = crate::load("examples/studio.json").unwrap();
    s.definition["layout"] = json!({"type":"row","navigation":"spatial","children":[
        {"text":"Film", "action_id":11}, {"text":"Audio", "action":"select"}
    ]});
    s.definition["meta"]["ozma_ir"]["composition"] = json!({
        "mode":"feature", "anchor":"focus", "motifs":{"11":"cinema", "7":"audio"}
    });
    let mut m = Model::default();
    m.update(Event::Display(s));
    let mut cache = Default::default();
    let old = Frame::new(&m, None, 0, &mut cache);
    m.key(crate::Key::Right);
    let next = Frame::new(&m, None, 0, &mut cache);
    let Some(Dirty::Borders([Some(_), Some(_)], Some(header))) = next.dirty(&old, &m) else {
        panic!("expected both borders and a feature header");
    };
    let expected = COPY.union(ART);
    assert_eq!(
        (header.x, header.y, header.w, header.h),
        (expected.x, expected.y, expected.w, expected.h)
    );
    let pressed = Frame::new(&m, m.focus, 0, &mut cache);
    assert!(matches!(pressed.dirty(&old, &m), Some(Dirty::Region(_))));
}
