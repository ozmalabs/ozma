use super::{text, Snapshot, Value};

#[derive(Clone, Copy)]
pub struct Theme {
    pub background: u32,
    pub panel: u32,
    pub foreground: u32,
    pub muted: u32,
    pub accent: u32,
    pub track: u32,
    pub size: Option<f32>,
    pub tracking: f32,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            background: 0x0c1921,
            panel: 0x172a34,
            foreground: 0xf5fbfa,
            muted: 0xacc6c7,
            accent: 0x65f1c2,
            track: 0x405561,
            size: None,
            tracking: 0.,
        }
    }
}

pub fn color(v: &Value, s: &Snapshot) -> Option<u32> {
    let raw = text(v, s);
    let hex = raw.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        3 => Some(
            hex.chars()
                .fold(0, |rgb, c| rgb * 256 + c.to_digit(16).unwrap() * 17),
        ),
        6 => u32::from_str_radix(hex, 16).ok(),
        _ => None,
    }
}

impl Theme {
    fn apply(&mut self, v: &Value, s: &Snapshot) {
        for (key, slot) in [
            ("background", &mut self.background),
            ("surface", &mut self.panel),
            ("foreground", &mut self.foreground),
            ("muted", &mut self.muted),
            ("accent", &mut self.accent),
            ("track", &mut self.track),
        ] {
            if let Some(c) = color(&v[key], s) {
                *slot = c;
            }
        }
        self.foreground = color(&v["text_color"], s).unwrap_or(self.foreground);
        self.panel = color(&v["panel"], s).unwrap_or(self.panel);
        let t = &v["typography"];
        if let Some(size) = v["font_size"]
            .as_f64()
            .or_else(|| t["size_px"].as_f64())
            .or_else(|| t["size_pt"].as_f64().map(|pt| pt * 4. / 3.))
        {
            self.size = Some(size.clamp(8., 160.) as f32);
        }
        if let Some(spacing) = t["tracking"].as_f64() {
            self.tracking = spacing.clamp(0., 12.) as f32;
        }
    }
    pub fn styled(mut self, n: &Value, s: &Snapshot) -> Self {
        let theme = n.get("theme").unwrap_or(&n["style"]["theme"]);
        if theme == "light" {
            self = Self {
                background: 0xf0f4fa,
                panel: 0xffffff,
                foreground: 0x122438,
                muted: 0x455974,
                accent: 0x006952,
                track: 0xc1d2df,
                ..Self::default()
            };
        }
        for layer in [
            theme,
            &theme["colors"],
            &theme["tokens"],
            &n["style"],
            &n["style"]["tokens"],
            n,
        ] {
            self.apply(layer, s);
        }
        self
    }
}
