use super::{highlight_color as mix, Area, Canvas, Model};
use ab_glyph::{point, Font, ScaleFont};

// The landscape is fixed across focus moves; only the copy needs invalidating.
pub(super) const COPY: Area = Area {
    x: 54,
    y: 12,
    w: 704,
    h: 194,
};
const ART: Area = Area {
    x: 760,
    y: 12,
    w: 460,
    h: 184,
};

impl Canvas {
    // Fit short lines at display size, then elide at a legible minimum scale.
    fn feature_line(&mut self, text: &str, y: f32, size: f32, min: f32, color: u32) {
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
        self.glyph_line(&line, point(70., y), (size * scale).into(), 0., color);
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
                self.feature_line(
                    label,
                    if detail.is_empty() { 144. } else { 125. },
                    84.,
                    42.,
                    t.foreground,
                );
                self.feature_line(detail, 179., 34., 26., t.muted);
            }
        }
        if !self.clip.intersects(ART) {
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
