use super::{Area, Theme, Value};

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Panels {
    gap: usize,
    pub radius: usize,
    pub border_radius: usize,
}

impl Default for Panels {
    fn default() -> Self {
        Self {
            gap: 6,
            radius: 8,
            border_radius: 10,
        }
    }
}

impl Panels {
    pub fn pad(self, a: Area) -> usize {
        if a.h < 56 {
            1
        } else {
            self.gap
        }
    }
}

// Resolve only literal preset names. Apply the ordinary theme cascade afterwards,
// including explicit values equal to the original defaults.
pub(super) fn defaults(definition: &Value) -> (Theme, Panels) {
    let hints = &definition["meta"]["ozma_ir"]["appearance"];
    let mut theme = Theme::default();
    let mut panels = Panels::default();
    let (matte, luminous) = match hints["palette"].as_str() {
        Some("warm") => {
            theme.background = 0x201815;
            theme.panel = 0x342823;
            theme.track = 0x5d483e;
            theme.accent = 0xffc080;
            (0x2c221e, 0x453127)
        }
        Some("cool") => {
            theme.background = 0x10182a;
            theme.panel = 0x1c2a40;
            theme.track = 0x36506f;
            theme.accent = 0x86dfff;
            (0x172236, 0x233958)
        }
        _ => (0x13232b, 0x20404b),
    };
    theme.panel = match hints["material"].as_str() {
        Some("matte") => matte,
        Some("luminous") => luminous,
        _ => theme.panel,
    };
    theme.tracking = match hints["typography"].as_str() {
        Some("technical") => 1.5,
        Some("editorial") => 0.5,
        _ => theme.tracking,
    };
    panels.gap = match hints["density"].as_str() {
        Some("compact") => 3,
        Some("comfortable") => 8,
        _ => panels.gap,
    };
    (panels.radius, panels.border_radius) = match hints["shape"].as_str() {
        Some("square") => (0, 0),
        Some("rounded") => (16, 18),
        _ => (panels.radius, panels.border_radius),
    };
    (theme, panels)
}
